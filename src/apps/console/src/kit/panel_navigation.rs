//! Navigation within a panel. Only the current tab is in the Tab order.

use gpui_kit::{
    base::A11yDisabledExt as _, div, prelude::FluentBuilder as _, px, AnyElement, App, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, Orientation, ParentElement as _,
    RenderOnce, Role, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use std::rc::Rc;

use super::{colors, look::hsla, palette, points};

pub fn tabs<const N: usize>(
    name: &'static str,
    labels: [&'static str; N],
    selected: usize,
    handles: &[FocusHandle; N],
    compact: bool,
    activate: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let colors = colors(cx);
    let edge = hsla(palette(cx).edge);
    let hover = hsla(palette(cx).hover);
    let handles = handles.clone();
    let activate = Rc::new(activate);
    let tabs = labels.into_iter().enumerate().map(|(index, label)| {
        let activate = activate.clone();
        let focus = handles[index]
            .clone()
            .tab_index(0)
            .tab_stop(index == selected);
        let current = index == selected;
        div()
            .id(label)
            .test_support()
            .role(Role::Tab)
            .aria_label(label)
            .aria_selected(current)
            .track_focus(&focus)
            .flex_none()
            .cursor_pointer()
            .pr(points(4.))
            .py(if compact { px(3.) } else { px(5.) })
            .border_b_2()
            .border_color(if current {
                colors.ink
            } else {
                gpui_kit::transparent_black()
            })
            .text_color(if current { colors.ink } else { colors.quiet })
            .focus_visible(|style| style.bg(hover).border_color(colors.strong))
            .hover(|style| style.bg(hover))
            .on_click(move |_, window, cx| {
                window.focus(&focus, cx);
                activate(index, window, cx);
            })
            .child(label)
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
        .gap_x(points(7.))
        .px(points(24.))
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
            .rounded(px(5.))
            .px(points(8.))
            .py(points(5.))
            .when(index == selected, |item| {
                item.bg(hsla(palette.selected))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            })
            .hover(|item| item.bg(hsla(palette.hover)))
            .child(label);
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
        let (scroll, previous) = state.read(cx);
        let scroll = scroll.clone();
        let layout = (
            self.selected,
            window.viewport_size(),
            super::text_size::percent(cx),
        );
        if *previous != Some(layout) {
            scroll.scroll_to_item(self.selected);
            state.update(cx, |(_, previous), _| *previous = Some(layout));
        }
        let area = div()
            .id("settings-index")
            .test_support()
            .role(Role::Navigation)
            .aria_label(self.name)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(2.))
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .children(self.items);
        super::indexed_scroll(area, &scroll)
    }
}

pub fn symbol(symbol: super::Symbol, cx: &App) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(points(24.))
        .text_color(colors(cx).ink)
        .child(symbol.icon().size(points(16.)))
}
