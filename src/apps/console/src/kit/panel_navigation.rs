//! Navigation within a panel. Only the current tab is in the Tab order.

use super::measure;
use gpui_kit::{
    AnyElement, App, Div, ElementId, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, Orientation, ParentElement as _, RenderOnce, Role, ScrollHandle, Stateful,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::{A11yDisabledExt as _, ObservedElement, StyledExt as _},
    canvas, div,
    prelude::FluentBuilder as _,
};
use std::rc::Rc;

use super::{colors, look::hsla, palette};

pub fn tabs<const N: usize>(
    name: &'static str,
    labels: [&'static str; N],
    selected: usize,
    handles: &[FocusHandle; N],
    space: super::TabSpace,
    activate: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let edge = hsla(palette(cx).edge);
    let handles = handles.clone();
    let activate = Rc::new(activate);
    let tabs = labels.into_iter().enumerate().map(|(index, label)| {
        let activate = activate.clone();
        let focus = handles[index]
            .clone()
            .tab_index(0)
            .tab_stop(index == selected);
        super::tab::tab(label, index == selected, &focus, space, cx)
            .on_click(move |_, window, cx| {
                window.focus(&focus, cx);
                activate(index, window, cx);
            })
            .a11y_disabled(false)
    });
    let row = div()
        .id("service-views")
        .test_support()
        .role(Role::TabList)
        .aria_label(name)
        .aria_orientation(Orientation::Horizontal)
        .flex()
        .flex_none()
        .flex_wrap()
        .gap_x(match space {
            super::TabSpace::Standard => measure::XL,
            super::TabSpace::Compact => measure::XS,
        })
        .gap_y(match space {
            super::TabSpace::Standard => measure::XS,
            super::TabSpace::Compact => measure::NONE,
        })
        .px(super::measure::XL)
        .border_b_1()
        .border_color(edge)
        .children(tabs);
    row.on_key_down(move |event: &KeyDownEvent, window, cx| {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let Some(at) = handles.iter().position(|tab| tab.is_focused(window)) else {
            return;
        };
        let next = match event.keystroke.key.as_str() {
            "left" | "up" => (at + N - 1) % N,
            "right" | "down" => (at + 1) % N,
            "home" => 0,
            "end" => N - 1,
            "enter" | "space" => at,
            _ => return,
        };
        window.focus(&handles[next], cx);
        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
            activate(next, window, cx);
        }
        cx.stop_propagation();
    })
    .into_any_element()
}

pub fn index<const N: usize>(
    name: &'static str,
    labels: [&'static str; N],
    selected: usize,
    narrow: bool,
    move_to: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    if narrow {
        let options = labels
            .into_iter()
            .map(|label| super::Pick {
                label: label.into(),
                refused: None,
            })
            .collect();
        return super::menu::pick("settings-index", name, options, Some(selected), move_to)
            .into_any_element();
    }
    let move_to = Rc::new(move_to);
    let palette = palette(cx);
    let items = labels.into_iter().enumerate().map(|(index, label)| {
        let move_to = move_to.clone();
        let surface = div()
            .flex_none()
            .relative()
            .pl(measure::SM)
            .pr(measure::XS)
            .flex()
            .items_center()
            .min_h(measure::BAR_BUTTON)
            .py(measure::XS)
            .line_height(measure::SETTING_LINE)
            .text_color(hsla(if index == selected {
                palette.ink
            } else {
                palette.quiet
            }))
            .children((index == selected).then(|| {
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(measure::DOUBLE_EDGE)
                    .bg(hsla(palette.ink))
            }))
            .hover(|item| item.text_color(hsla(palette.ink)))
            // A long name goes on below itself instead of outside the index.
            .child(
                div()
                    .id("setting-link-text")
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .child(label),
            );
        super::pressable(
            ("setting-link", index),
            label,
            surface,
            move |_, window, cx| {
                move_to(index, window, cx);
            },
        )
        .chosen(index == selected)
    });
    SideIndex {
        name,
        selected,
        items: items.map(IntoElement::into_any_element).collect(),
    }
    .into_any_element()
}

#[derive(IntoElement)]
struct SideIndex {
    name: &'static str,
    selected: usize,
    items: Vec<AnyElement>,
}

impl RenderOnce for SideIndex {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state("side-index", cx, |_, _| (ScrollHandle::new(), None));
        let scroll = state.read(cx).0.clone();
        let selected = self.selected;
        let size = super::text_size::percent(cx);
        let viewport = canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                let layout = (selected, bounds.size.height, size);
                if state.read(cx).1 == Some(layout) {
                    return;
                }
                window.defer(cx, {
                    let state = state.clone();
                    move |window, cx| {
                        state.update(cx, |(scroll, previous), _| {
                            scroll.scroll_to_item(selected);
                            *previous = Some(layout);
                        });
                        window.refresh();
                    }
                });
            },
        )
        .absolute()
        .inset_0();
        let area = div()
            .id("settings-index")
            .test_support()
            .role(Role::Navigation)
            .aria_label(self.name)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(measure::DOUBLE_EDGE)
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .children(self.items);
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(viewport)
            .child(super::indexed_scroll(area, &scroll))
    }
}

pub(super) fn index_links(name: &'static str) -> ObservedElement<Stateful<Div>> {
    div()
        .id("settings-index")
        .test_support()
        .role(Role::Navigation)
        .aria_label(name)
        .flex()
}

pub(super) fn index_link(
    id: impl Into<ElementId>,
    name: &'static str,
    current: bool,
    on_select: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> super::Pressable {
    let palette = palette(cx);
    let hover = hsla(palette.hover);
    let surface = div()
        .rounded(measure::CONTROL_CORNER)
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .ml(-measure::EDGE)
        .px(measure::SM)
        .py(measure::INDEX_INSET)
        .when(current, |item| {
            item.bg(hover).text_color(hsla(palette.ink)).font_semibold()
        })
        .hover(move |item| item.bg(hover))
        .child(div().id("settings-index-label").test_support().child(name));
    super::pressable(id, name, surface, move |_, window, cx| {
        on_select(window, cx);
    })
    .chosen(current)
}

pub fn symbol(symbol: super::Symbol, cx: &App) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(measure::XL)
        .text_color(colors(cx).ink)
        .child(symbol.icon().size(measure::LG))
}

/// The rows of the settings index and the content it points to share the same top.
pub(crate) fn detail_settings_layout(
    beside: Option<AnyElement>,
    content: impl IntoElement,
    narrow: bool,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .gap(measure::XL)
        .px(measure::XL)
        .py(measure::LG)
        .when(narrow, |frame| frame.flex_col())
        .children(beside.map(|menu| {
            div()
                .flex_none()
                .min_h_0()
                .flex()
                .flex_col()
                .when(!narrow, |index| index.w(measure::PANEL_INDEX))
                .child(menu)
        }))
        .child(content)
}

pub(crate) fn detail_settings_scroll(
    inline: Option<AnyElement>,
    items: impl IntoIterator<Item = AnyElement>,
    scroll: &ScrollHandle,
) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    div()
        .id("settings-scroll")
        .test_support()
        .track_scroll(scroll)
        .min_h_0()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(measure::LG)
        .overflow_y_scroll()
        .children(inline.map(|menu| div().flex_none().child(menu)))
        .children(items)
}

pub(crate) fn detail_setting(
    index: usize,
    title: Option<&'static str>,
    focus: &FocusHandle,
    action: Option<AnyElement>,
    section: AnyElement,
) -> impl IntoElement {
    div()
        .id(("setting", index))
        .test_support()
        .flex()
        .flex_col()
        .flex_none()
        .gap(measure::SM)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .when(title.is_some(), |heading| {
                    heading.min_h(measure::BAR_BUTTON)
                })
                .child(
                    div()
                        .id("setting-title")
                        .test_support()
                        .track_focus(focus)
                        .when_some(title, |heading, title| {
                            heading
                                .role(Role::Heading)
                                .aria_level(3)
                                .aria_label(title)
                                .line_height(measure::SETTING_LINE)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .child(title)
                        })
                        .a11y_disabled(false),
                )
                .children(action),
        )
        .child(section)
}
