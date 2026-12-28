//! The bar of places at the left, and the bar above a screen: where you are,
//! what else is there and the one main action.

use gpui_kit::{
    base::A11yDisabledExt as _,
    component::{
        button::{Button, ButtonVariants as _},
        ActiveTheme as _, Disableable as _, StyledExt as _,
    },
    div,
    prelude::FluentBuilder as _,
    px, AnyElement, App, FocusHandle, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    Orientation, ParentElement as _, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
};

use super::{
    look::{hsla, palette, Symbol},
    system::is_lined,
    OnSelect,
};

/// The line around a place. What is chosen has one when its tone alone would
/// be too faint.
fn edge(chosen: bool, cx: &App) -> Hsla {
    if chosen && is_lined(cx) {
        hsla(palette(cx).edge)
    } else {
        gpui_kit::transparent_black()
    }
}

/// One place to go to in a bar.
pub struct Place {
    pub title: &'static str,
    /// The side bar draws it. The bar above a screen has only words.
    pub symbol: Option<Symbol>,
    pub current: bool,
    pub focus: FocusHandle,
    pub on_select: OnSelect,
}

/// Which of `count` places a key moves to from the one at `at`.
fn step(key: &str, at: usize, count: usize, orientation: Orientation) -> Option<usize> {
    let (back, on) = match orientation {
        Orientation::Vertical => ("up", "down"),
        Orientation::Horizontal => ("left", "right"),
    };
    match key {
        "home" => Some(0),
        "end" => count.checked_sub(1),
        key if key == back => Some(at.saturating_sub(1)),
        key if key == on => Some((at + 1).min(count.saturating_sub(1))),
        _ => None,
    }
}

/// Moves the focus between the places. A bar is one stop for Tab: its arrow
/// keys, Home and End go from one place to the next.
fn walk(
    places: &[Place],
    orientation: Orientation,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
    let handles: Vec<_> = places.iter().map(|place| place.focus.clone()).collect();
    move |event, window, cx| {
        let Some(at) = handles.iter().position(|handle| handle.is_focused(window)) else {
            return;
        };
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        if let Some(next) = step(&keystroke.key, at, handles.len(), orientation) {
            window.focus(&handles[next], cx);
            cx.stop_propagation();
        }
    }
}

/// The place that Tab stops at: the one with the focus, or else the current.
fn stop(places: &[Place], window: &Window) -> usize {
    let focused = places
        .iter()
        .position(|place| place.focus.is_focused(window));
    focused
        .or_else(|| places.iter().position(|place| place.current))
        .unwrap_or(0)
}

/// The main places of the application, each a symbol with its word below it.
/// The last one, which is the person's own, stands apart at the bottom.
/// `status` says who is signed in, for a screen reader.
pub fn side_bar(
    name: &'static str,
    places: Vec<Place>,
    status: impl Into<SharedString>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let (ink, quiet) = (cx.theme().foreground, cx.theme().muted_foreground);
    let (chosen, hover) = (hsla(palette(cx).selected), hsla(palette(cx).hover));
    let ring = cx.theme().ring;
    let status = status.into();
    let stop = stop(&places, window);
    let walk = walk(&places, Orientation::Vertical);
    let last = places.len().saturating_sub(1);
    let places = places.into_iter().enumerate().map(move |(index, place)| {
        let color = if place.current { ink } else { quiet };
        let on_select = place.on_select;
        div()
            .id(place.title)
            .test_support()
            .role(Role::Tab)
            .aria_label(place.title)
            .aria_selected(place.current)
            .when(index == last, |this| {
                this.mt_auto().aria_description(status.clone())
            })
            .track_focus(&place.focus.tab_index(0).tab_stop(index == stop))
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .justify_center()
            .gap_1()
            .w_16()
            .h(super::points(52.))
            .border_2()
            .border_color(edge(place.current, cx))
            .rounded(px(12.))
            .cursor_pointer()
            .text_color(color)
            .map(|this| {
                if place.current {
                    this.bg(chosen)
                } else {
                    this.hover(|style| style.bg(hover))
                }
            })
            .focus_visible(|style| style.border_color(ring))
            .on_click(move |_, window, cx| on_select(window, cx))
            .children(
                place
                    .symbol
                    .map(|symbol| symbol.icon().size_5().text_color(color)),
            )
            .child(
                div()
                    .text_size(super::points(11.))
                    .when(place.current, |this| this.font_medium())
                    .child(place.title),
            )
            // A bar scrolls only to the controls that are wrapped in this.
            .a11y_disabled(false)
    });
    div()
        .id("navigation")
        .role(Role::Navigation)
        .aria_label(name)
        .flex()
        .flex_none()
        .flex_col()
        .w_20()
        .h_full()
        .bg(hsla(palette(cx).grouped))
        .when(is_lined(cx), |bar| {
            bar.border_r_1().border_color(hsla(palette(cx).edge))
        })
        // Large text in a small window leaves no room for all of them.
        .child(super::scrolling(
            "places-area",
            div().flex().flex_col().child(
                div()
                    .id("places")
                    .role(Role::TabList)
                    .aria_label(name)
                    .aria_orientation(Orientation::Vertical)
                    .on_key_down(walk)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .w_full()
                    .flex_1()
                    .py_3()
                    .children(places),
            ),
        ))
}

/// The screens inside one place, as words. The current one has a surface.
pub fn tabs(name: &'static str, places: Vec<Place>, window: &Window, cx: &App) -> impl IntoElement {
    let (ink, quiet) = (cx.theme().foreground, cx.theme().muted_foreground);
    let (chosen, hover) = (hsla(palette(cx).selected), hsla(palette(cx).hover));
    let ring = cx.theme().ring;
    let stop = stop(&places, window);
    let walk = walk(&places, Orientation::Horizontal);
    let places = places.into_iter().enumerate().map(move |(index, place)| {
        let on_select = place.on_select;
        div()
            .id(place.title)
            .test_support()
            .role(Role::Tab)
            .aria_label(place.title)
            .aria_selected(place.current)
            .track_focus(&place.focus.tab_index(0).tab_stop(index == stop))
            .flex()
            .items_center()
            .h_7()
            .px(super::points(10.))
            .border_2()
            .border_color(edge(place.current, cx))
            .rounded(px(8.))
            .cursor_pointer()
            .text_sm()
            .map(|this| {
                if place.current {
                    this.bg(chosen).text_color(ink).font_medium()
                } else {
                    this.text_color(quiet).hover(|style| style.bg(hover))
                }
            })
            .focus_visible(|style| style.border_color(ring))
            .on_click(move |_, window, cx| on_select(window, cx))
            .child(place.title)
            .a11y_disabled(false)
    });
    div()
        .id("tabs")
        .role(Role::TabList)
        .aria_label(name)
        .aria_orientation(Orientation::Horizontal)
        .on_key_down(walk)
        .flex()
        .flex_wrap()
        .gap_1()
        .children(places)
}

/// The one thing that a screen is most often opened to do.
pub struct MainAction {
    pub id: &'static str,
    pub label: &'static str,
    pub enabled: bool,
    pub on_click: OnSelect,
}

impl MainAction {
    fn render(self) -> impl IntoElement {
        let on_click = self.on_click;
        Button::new(self.id)
            .primary()
            .label(self.label)
            .disabled(!self.enabled)
            .on_click(move |_, window, cx| on_click(window, cx))
    }
}

/// The bar above a screen. `before` is Back and Forward, `notice` something
/// about the whole application, such as a lost connection, `place` where the
/// screen looks, such as the organisation, and `tools` what it offers besides.
pub fn top_bar(
    before: Vec<AnyElement>,
    title: impl Into<SharedString>,
    place: Vec<AnyElement>,
    notice: Option<AnyElement>,
    tools: Option<AnyElement>,
    action: Option<MainAction>,
    cx: &App,
) -> impl IntoElement {
    // Larger text gets a second line where one is too short.
    let large = super::text_size::percent(cx) > 100;
    // Beside menus stands the short name of a place. A long name of one thing
    // stands alone, and is cut off where there is no room.
    let title = div()
        .min_w_0()
        .truncate()
        .when(!place.is_empty(), |title| title.flex_none())
        .child(super::title(title));
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_4()
        .map(|this| {
            if large {
                this.flex_wrap().min_h(super::points(56.)).py_2()
            } else {
                this.h(super::points(56.))
            }
        })
        .px_6()
        // The arrow, not the edge of its button, lines up with the screen.
        .child(
            div()
                .flex()
                .flex_none()
                .gap_1()
                .ml(px(-8.))
                .children(before),
        )
        .child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .gap_2()
                .map(|this| {
                    if large {
                        this.flex_wrap().min_w(super::points(140.))
                    } else {
                        this.min_w_0()
                    }
                })
                .child(title)
                .children(place),
        )
        .children(notice)
        .children(tools.map(|tools| {
            let around = div().flex().flex_none().max_w_full();
            around.child(tools)
        }))
        .children(action.map(MainAction::render))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keys_walk_along_a_bar_and_stop_at_its_ends() {
        use Orientation::{Horizontal, Vertical};
        for (key, at, orientation, expected) in [
            ("down", 0, Vertical, Some(1)),
            ("down", 4, Vertical, Some(4)),
            ("up", 0, Vertical, Some(0)),
            ("end", 1, Vertical, Some(4)),
            ("home", 3, Horizontal, Some(0)),
            ("right", 1, Horizontal, Some(2)),
            // The other direction is for what is around the bar.
            ("right", 1, Vertical, None),
            ("down", 1, Horizontal, None),
        ] {
            assert_eq!(step(key, at, 5, orientation), expected, "{key} from {at}");
        }
    }
}
