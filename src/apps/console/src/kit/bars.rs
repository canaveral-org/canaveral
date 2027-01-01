//! The bar of places at the left, and the bar above a screen: where you are,
//! what else is there and the one main action.

use super::measure;
use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Div, FocusHandle, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, Orientation, ParentElement as _,
    PathBuilder, Pixels, PlatformTarget, Rems, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, anchored,
    base::{A11yDisabledExt as _, ObservedElement},
    canvas,
    component::{ActiveTheme as _, StyledExt as _},
    deferred, div, point,
    prelude::FluentBuilder as _,
    px,
};

use crate::model::{
    look::{Kind, Tone},
    text::frame,
};

use super::{
    OnSelect, arrows,
    look::{Symbol, hsla, palette},
    system::is_lined,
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
    let count = handles.len();
    arrows::walk(handles, move |key, at| step(key, at, count, orientation))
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

type FrameControl = ObservedElement<Stateful<Div>>;
pub(crate) const INSET: Rems = measure::SM;

pub(crate) fn narrow_bar(window: &Window, cx: &App) -> bool {
    super::text_size::in_points(window.viewport_size().width, cx) < super::measure::WIDE_WINDOW
}

pub(crate) fn chrome(cx: &App) -> Hsla {
    hsla(palette(cx).chrome)
}

fn quiet(cx: &App) -> Hsla {
    hsla(palette(cx).quiet)
}

fn control(
    id: &'static str,
    name: SharedString,
    role: Role,
    focus: Option<&FocusHandle>,
    cx: &App,
) -> FrameControl {
    div()
        .id(id)
        .test_support()
        .role(role)
        .aria_label(name)
        .when_some(focus, |button, focus| button.track_focus(focus))
        .relative()
        .flex()
        .items_center()
        .flex_none()
        .h(measure::BAR_BUTTON)
        .rounded(measure::CONTROL_CORNER)
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(hsla(palette(cx).hover))
                .text_color(cx.theme().foreground)
        })
}

/// Draw the outline over the control so pixel rounding cannot move its contents.
fn frame_outline(
    button: FrameControl,
    color: Hsla,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
) -> FrameControl {
    let edge = if focus.is_focused(window) && window.last_input_was_keyboard() {
        cx.theme().ring
    } else {
        color
    };
    button.child(
        div()
            .absolute()
            .inset_0()
            .rounded(measure::CONTROL_CORNER)
            .border_1()
            .border_color(edge),
    )
}

fn tip(button: FrameControl, name: SharedString, focused: bool, cx: &App) -> FrameControl {
    let ink = cx.theme().foreground;
    let surround = chrome(cx);
    let show = move |name| {
        div()
            .id("rail-tip")
            .test_support()
            .rounded(measure::CONTROL_CORNER)
            .bg(ink)
            .text_color(surround)
            .text_size(measure::DETAIL)
            .px(measure::SM)
            .py(measure::XS)
            .max_w(measure::MENU)
            .truncate()
            .child(name)
            .into_any_element()
    };
    if focused {
        button.child(
            div()
                .absolute()
                .left(measure::HISTORY_MARK_WIDTH)
                .top(measure::XS)
                .child(deferred(anchored().child(show(name))).with_priority(2)),
        )
    } else {
        button.tooltip(move |_, cx| {
            let name = name.clone();
            cx.new(|_| RailTip { name, show }).into()
        })
    }
}

struct RailTip<F> {
    name: SharedString,
    show: F,
}

impl<F: Fn(SharedString) -> AnyElement + 'static> gpui_kit::Render for RailTip<F> {
    fn render(&mut self, window: &mut Window, _: &mut gpui_kit::Context<Self>) -> impl IntoElement {
        let y = window.mouse_position().y;
        anchored()
            .position(point(
                measure::MENU_TIP_ANCHOR.to_pixels(window.rem_size()),
                y,
            ))
            .snap_to_window_with_margin(measure::WINDOW_MARGIN)
            .child((self.show)(self.name.clone()))
    }
}

/// A menu or action in the frame, with its icon on the same line as the rail.
fn frame_button(
    id: &'static str,
    name: SharedString,
    focus: &FocusHandle,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> FrameControl {
    control(
        id,
        name,
        Role::Button,
        Some(&focus.clone().tab_stop(true)),
        cx,
    )
    .on_click(on_click)
}

pub(crate) fn reveal_control(button: FrameControl) -> impl IntoElement {
    button.a11y_disabled(false)
}

/// Passes the rendered button's bounds to its menu, including on a key press.
fn anchored_menu_button(
    id: &'static str,
    name: SharedString,
    focus: &FocusHandle,
    expanded: bool,
    on_click: impl Fn(&Bounds<Pixels>, &mut Window, &mut App) + 'static,
    cx: &App,
) -> (FrameControl, impl FnOnce(FrameControl) -> Div) {
    let bounds = Rc::new(Cell::new(None));
    let on_click = {
        let bounds = bounds.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            if let Some(bounds) = bounds.get() {
                on_click(&bounds, window, cx);
            }
        }
    };
    let wrap = move |button: FrameControl| {
        div()
            .flex()
            .min_w_0()
            .on_children_prepainted(move |children, _, _| bounds.set(children.first().copied()))
            .child(reveal_control(button))
    };
    let button = frame_button(id, name, focus, on_click, cx).when(expanded, |button| {
        button.capture_any_mouse_down(|_, window, _| window.prevent_default())
    });
    (button, wrap)
}

pub(crate) struct ClusterControl<'a> {
    pub title: &'a str,
    pub full: &'a str,
    pub tone: Tone,
    pub state: &'static str,
    pub notice: Option<String>,
    pub narrow: bool,
    pub expanded: bool,
}

pub(crate) fn cluster_button(
    ClusterControl {
        title,
        full,
        tone,
        state,
        notice,
        narrow,
        expanded,
    }: ClusterControl<'_>,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&Bounds<Pixels>, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let name = SharedString::from(frame::cluster(
        if full.is_empty() { title } else { full },
        state,
    ));
    let mark = div()
        .id("cluster-mark")
        .test_support()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(measure::LG)
        .child(super::mark::mark(tone, 10.));
    let (button, wrap) =
        anchored_menu_button("cluster-menu", name.clone(), focus, expanded, on_click, cx);
    let button = frame_outline(button, edge(false, cx), focus, window, cx).aria_expanded(expanded);
    let button = if narrow {
        button
            .size(measure::BAR_BUTTON)
            .child(rail_center(mark, measure::ICON))
            .when(!expanded, |button| {
                rail_tip(button, name.clone(), focus, window, cx)
            })
    } else {
        button
            .w(measure::WIDE_CONTROL)
            .h(measure::BAR - INSET)
            .pl(measure::SM)
            .pr(measure::SM)
            .gap(measure::LG)
            .child(mark)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(measure::DETAIL)
                    .child(
                        div()
                            .truncate()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(title.to_owned()),
                    )
                    .child(
                        div()
                            .id(if notice.is_some() {
                                "session"
                            } else {
                                "cluster-state"
                            })
                            .test_support()
                            .role(Role::Label)
                            .aria_label(notice.unwrap_or_else(|| state.into()))
                            .truncate()
                            .text_size(measure::HINT)
                            .text_color(quiet(cx))
                            .child(state),
                    ),
            )
            .child(frame_icon(
                super::Icon::ChevronDown,
                measure::RAIL_CARET,
                cx,
            ))
            .when(!expanded, |button| {
                button.tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(window, cx)
                })
            })
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(measure::BAR)
        .relative()
        .children((!narrow).then(|| bar_edge(cx).bottom_0()))
        .pt(if narrow { measure::LG } else { measure::NONE })
        .pl(measure::SM)
        .child(wrap(button))
}

pub(crate) struct AccountControl<'a> {
    pub me: Option<&'a str>,
    pub narrow: bool,
    pub expanded: bool,
    pub selected: bool,
    pub notice: String,
}

pub(crate) fn account_button(
    AccountControl {
        me,
        narrow,
        expanded,
        selected,
        notice,
    }: AccountControl<'_>,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&Bounds<Pixels>, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let signed_in = me.is_some();
    let (name, mark) = match me {
        Some(name) => (
            name,
            div()
                .id("initials")
                .test_support()
                .child(initials(name, cx))
                .into_any_element(),
        ),
        None => (
            frame::ACCOUNT,
            rail_icon("initials", Symbol::Account, cx).into_any_element(),
        ),
    };
    let label = SharedString::from(if signed_in {
        frame::account(name)
    } else {
        name.into()
    });
    let (button, wrap) =
        anchored_menu_button("person-menu", label.clone(), focus, expanded, on_click, cx);
    let button = frame_outline(button, edge(selected, cx), focus, window, cx)
        .aria_selected(selected)
        .aria_expanded(expanded)
        .aria_description(notice)
        .when(selected, |button| button.bg(hsla(palette(cx).selected)));
    let button = if narrow {
        button
            .size(measure::BAR_BUTTON)
            .child(rail_center(
                mark,
                if signed_in {
                    measure::XL
                } else {
                    measure::ICON
                },
            ))
            .when(!expanded, |button| {
                rail_tip(button, label.clone(), focus, window, cx)
            })
    } else {
        let leading = if signed_in { measure::XS } else { measure::SM };
        let gap = if signed_in { measure::MD } else { measure::LG };
        button
            .w(measure::WIDE_CONTROL)
            .pl(leading)
            .pr(measure::SM)
            .gap(gap)
            .child(mark)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(measure::DETAIL)
                    .child(name.to_owned()),
            )
            .child(frame_icon(super::Icon::Ellipsis, measure::ICON, cx))
            .when(!expanded, |button| {
                button.tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx)
                })
            })
    };
    wrap(button)
}

pub(crate) fn project_button(
    name: String,
    is_canvas: bool,
    expanded: bool,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&Bounds<Pixels>, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let (button, wrap) = anchored_menu_button(
        "project-menu",
        frame::project(&name).into(),
        focus,
        expanded,
        on_click,
        cx,
    );
    let button = frame_outline(button, edge(false, cx), focus, window, cx)
        .aria_expanded(expanded)
        .flex_shrink(1.)
        .min_w_0()
        .px(INSET)
        .gap(measure::SM)
        .text_size(measure::BODY)
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .child(
            div()
                .id("project-name")
                .test_support()
                .truncate()
                .child(if is_canvas {
                    div()
                        .id("screen-title")
                        .test_support()
                        .role(Role::Heading)
                        .aria_level(1)
                        .aria_label(name.clone())
                        .truncate()
                        .child(name)
                        .into_any_element()
                } else {
                    div().child(name).into_any_element()
                }),
        )
        .child(frame_icon(
            super::Icon::ChevronDown,
            measure::RAIL_CARET,
            cx,
        ));
    wrap(button)
}

pub(crate) fn rocket_button(
    name: &'static str,
    status: Option<(Tone, &'static str)>,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let label = if let Some((_, status)) = status {
        format!("{name}, {status}")
    } else {
        name.into()
    };
    // A glyph with an odd number of device pixels cannot sit across an
    // integer centre line without moving half a pixel to one side.
    let scale = window.scale_factor();
    let size = measure::ICON_LARGE.to_pixels(window.rem_size());
    let width = px((f32::from(size) * scale / 2.).round() * 2. / scale);
    let inset = (measure::BAR_BUTTON.to_pixels(window.rem_size()) - width) / 2.;
    let rocket = frame_button("rocket", name.into(), focus, on_click, cx)
        .w(measure::BAR_BUTTON)
        .child(
            div()
                .absolute()
                .left(inset)
                .top(inset)
                .size(width)
                .child(frame_glyph("rocket-icon", Symbol::Rocket, width, cx)),
        )
        .children(status.map(|(tone, status)| {
            div()
                .id("rocket-status")
                .test_support()
                .role(Role::Label)
                .aria_label(status)
                .absolute()
                .right(measure::EDGE_INSET)
                .bottom(measure::EDGE_INSET)
                .child(super::mark::mark(tone, 8.))
        }));
    let rocket = frame_outline(rocket, edge(false, cx), focus, window, cx);
    reveal_control(rail_tip(rocket, label.into(), focus, window, cx))
}

fn screen_gutter(in_project: bool) -> Rems {
    if in_project { measure::LG } else { measure::XL }
}

pub(crate) fn screen_inset(content: impl IntoElement, in_project: bool) -> Div {
    div()
        .px(screen_gutter(in_project))
        .py(measure::XL)
        .child(content)
}

pub(crate) fn chart_inset(content: impl IntoElement) -> Div {
    screen_inset(content, true).pt(measure::SM)
}

pub(crate) fn log_inset(content: impl IntoElement) -> Div {
    screen_inset(content, true)
        .pt(measure::SM)
        .pb(measure::SM)
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
}

/// The head of one resource: its kind, name and current state, then its actions.
pub fn detail_heading(
    kind: Kind,
    name: impl Into<SharedString>,
    standing: Option<(Tone, String)>,
    actions: Vec<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let identity = super::line("detail-identity", super::Gap::Related)
        .flex_grow(1.)
        .child(
            Symbol::Kind(kind)
                .icon()
                .size(measure::ICON_LARGE)
                .flex_none()
                .text_color(super::kind_color(kind, cx)),
        )
        .child(div().min_w_0().child(super::title(name)))
        .children(
            standing.map(|(tone, words)| super::status("detail-state", tone, words, cx).wraps()),
        );
    super::line("detail-heading", super::Gap::Related)
        .justify_between()
        .child(identity)
        .children(
            (!actions.is_empty())
                .then(|| super::line("detail-actions", super::Gap::Small).children(actions)),
        )
}

/// How much height a page's heading takes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadingSpace {
    Usual,
    /// A low window, where the space above the name goes to what is below it.
    Low,
    /// One small line, for a page that needs every other line of a low window.
    Line,
}

pub(crate) fn screen_heading(
    name: String,
    place: Vec<AnyElement>,
    actions: (Option<AnyElement>, Option<MainAction>),
    tabs: Option<AnyElement>,
    in_project: bool,
    space: HeadingSpace,
    detail: Option<AnyElement>,
) -> impl IntoElement {
    let title = if let Some(detail) = detail {
        detail
    } else if space == HeadingSpace::Line {
        div()
            .id("screen-title")
            .test_support()
            .role(Role::Heading)
            .aria_level(1)
            .aria_label(name.clone())
            .truncate()
            .text_size(measure::BODY)
            .font_semibold()
            .child(name)
            .into_any_element()
    } else {
        heading(name, place, actions).into_any_element()
    };
    div()
        .flex()
        .flex_none()
        .flex_col()
        .gap(measure::SM)
        .px(screen_gutter(in_project))
        .pt(match space {
            HeadingSpace::Usual => measure::LG,
            HeadingSpace::Low => measure::SM,
            HeadingSpace::Line => measure::XS,
        })
        .child(title)
        .children(tabs)
}

/// Places the visual inside a square control on the same grid at every scale.
fn rail_center(content: impl IntoElement, size: Rems) -> Div {
    let inset = measure::centred(measure::BAR_BUTTON, size);
    div()
        .absolute()
        .left(inset)
        .top(inset)
        .size(size)
        .child(content)
}

pub(crate) fn history_button(
    id: &'static str,
    (icon, label): (super::Icon, &'static str),
    enabled: bool,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let focus = focus.clone().tab_stop(true);
    let button = control(
        id,
        label.into(),
        Role::Button,
        enabled.then_some(&focus),
        cx,
    )
    .size(measure::BAR_BUTTON)
    .child(rail_center(
        div()
            .id("history-icon")
            .test_support()
            .size(measure::ICON)
            .child(frame_icon(icon, measure::ICON, cx)),
        measure::ICON,
    ));
    if enabled {
        frame_outline(button, edge(false, cx), &focus, window, cx)
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(label).build(window, cx)
            })
            .on_click(on_click)
            .a11y_disabled(false)
    } else {
        button
            .opacity(measure::DISABLED_CONTROL)
            .cursor_default()
            .a11y_disabled(true)
    }
}

pub(crate) fn rail_tip(
    button: FrameControl,
    name: SharedString,
    focus: &FocusHandle,
    window: &Window,
    cx: &App,
) -> FrameControl {
    tip(
        button,
        name,
        focus.is_focused(window) && window.last_input_was_keyboard(),
        cx,
    )
}

pub(crate) fn frame_icon(icon: super::Icon, size: Rems, cx: &App) -> impl IntoElement {
    div()
        .id("frame-icon")
        .test_support()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(measure::LG)
        .child(
            gpui_kit::component::Icon::new(icon)
                .size(size)
                .text_color(cx.theme().muted_foreground),
        )
}

pub(crate) fn rail_icon(id: &'static str, symbol: Symbol, cx: &App) -> impl IntoElement {
    frame_glyph(id, symbol, measure::ICON, cx)
}

fn frame_glyph(
    id: &'static str,
    symbol: Symbol,
    size: impl Into<gpui_kit::Length> + Copy,
    cx: &App,
) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .flex_none()
        .size(size)
        .child(symbol.icon().size(size).text_color(cx.theme().foreground))
}

pub(crate) fn initials(name: &str, cx: &App) -> impl IntoElement {
    super::portrait::avatar(name, super::measure::XL, cx)
}

pub(crate) fn side_bar(
    name: &'static str,
    places: Vec<Place>,
    cluster: Option<AnyElement>,
    account: AnyElement,
    narrow: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let stop = stop(&places, window);
    let walk = walk(&places, Orientation::Vertical);
    let chosen = hsla(palette(cx).selected);
    let short_project_rail = narrow && cluster.is_none() && super::is_low(window, cx);
    let split = (!narrow && cluster.is_some()).then(|| {
        places
            .iter()
            .take_while(|place| matches!(place.symbol, Some(Symbol::Projects | Symbol::Apps)))
            .count()
    });
    let places = places.into_iter().enumerate().map(|(index, place)| {
        let on_select = place.on_select;
        let size = if narrow {
            measure::BAR_BUTTON
        } else {
            measure::SIDEBAR - INSET - INSET
        };
        let name = SharedString::from(place.title);
        let button = control(
            place.title,
            name.clone(),
            Role::Tab,
            Some(
                &place
                    .focus
                    .clone()
                    .tab_index(0)
                    .tab_stop(narrow || index == stop),
            ),
            cx,
        )
        .aria_selected(place.current)
        .w(size)
        .when(short_project_rail, |button| {
            button.h(measure::SHORT_RAIL_TARGET)
        })
        .text_color(if place.current {
            cx.theme().foreground
        } else {
            cx.theme().muted_foreground
        })
        .when(place.current, |button| button.bg(chosen))
        .map(|button| frame_outline(button, edge(place.current, cx), &place.focus, window, cx))
        .map(|button| {
            if narrow {
                tip(
                    button.justify_center(),
                    name,
                    place.focus.is_focused(window) && window.last_input_was_keyboard(),
                    cx,
                )
            } else {
                button.pl(measure::SM).gap(measure::LG)
            }
        })
        .on_click(move |_: &ClickEvent, window, cx| on_select(window, cx))
        .children(place.symbol.map(|symbol| {
            let icon = div()
                .id("navigation-icon")
                .test_support()
                .size(measure::ICON)
                .flex_none()
                .child(symbol.icon().size(measure::ICON));
            if narrow && !short_project_rail {
                rail_center(icon, measure::ICON).into_any_element()
            } else {
                icon.into_any_element()
            }
        }))
        .when(!narrow, |button| {
            button.child(
                div()
                    .id("navigation-label")
                    .test_support()
                    .truncate()
                    .text_size(measure::BODY)
                    .child(place.title),
            )
        });
        div()
            .flex()
            .flex_col()
            .items_center()
            .when(split == Some(index) && index != 0, |row| {
                row.gap(INSET).child(
                    div()
                        .w(measure::SIDEBAR)
                        .h(measure::EDGE)
                        .bg(hsla(palette(cx).edge)),
                )
            })
            .child(button.a11y_disabled(false))
    });
    let width = if narrow {
        measure::BAR
    } else {
        measure::SIDEBAR
    };
    div()
        .id("navigation")
        .test_support()
        .role(Role::Navigation)
        .aria_label(name)
        .flex()
        .flex_none()
        .flex_col()
        .w(width)
        .min_h_0()
        .children(cluster)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(super::scrolling(
                    "places-area",
                    div().flex().flex_col().items_center().child(
                        div()
                            .id("places")
                            .role(Role::TabList)
                            .aria_label(name)
                            .aria_orientation(Orientation::Vertical)
                            .on_key_down(walk)
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(if short_project_rail {
                                measure::XS
                            } else {
                                INSET
                            })
                            .pt(if narrow && !short_project_rail {
                                measure::LG
                            } else {
                                measure::SM
                            })
                            .pb(INSET)
                            .children(places),
                    ),
                )),
        )
        .child(
            div()
                .relative()
                .flex_none()
                .pb(INSET)
                .pl(INSET)
                .when(!narrow, |footer| {
                    footer.pt(INSET).child(bar_edge(cx).top_0())
                })
                .child(account),
        )
}

pub(crate) fn bar_edge(cx: &App) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .h(measure::EDGE)
        .bg(hsla(palette(cx).edge))
}

/// The surround and the inset work surface use neighbouring palette levels.
pub(crate) fn frame(content: AnyElement, inset_below: bool, cx: &App) -> impl IntoElement {
    let palette = palette(cx);
    let surround = hsla(palette.chrome);
    div()
        .id("work-frame")
        .test_support()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .rounded(measure::FRAME_CORNER)
        .overflow_hidden()
        .bg(hsla(palette.canvas))
        .when(inset_below, |frame| frame.mb(INSET))
        .child(content)
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, (), window, _| {
                    frame_corners(bounds, surround, window);
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(measure::FRAME_CORNER)
                .border_1()
                .border_color(hsla(palette.edge)),
        )
}

/// Overflow clips children to a rectangle. Paint the surround back into the
/// four corners before drawing the rounded border.
fn frame_corners(bounds: Bounds<Pixels>, surround: Hsla, window: &mut Window) {
    let (left, top, right, bottom) = (bounds.left(), bounds.top(), bounds.right(), bounds.bottom());
    let r = measure::FRAME_CORNER
        .min(bounds.size.width / 2.)
        .min(bounds.size.height / 2.);
    if r <= measure::ORIGIN {
        return;
    }
    let mut path = PathBuilder::fill();
    for (corner, from, to) in [
        (point(left, top), point(left + r, top), point(left, top + r)),
        (
            point(right, top),
            point(right, top + r),
            point(right - r, top),
        ),
        (
            point(right, bottom),
            point(right - r, bottom),
            point(right, bottom - r),
        ),
        (
            point(left, bottom),
            point(left, bottom - r),
            point(left + r, bottom),
        ),
    ] {
        path.move_to(corner);
        path.line_to(from);
        path.arc_to(point(r, r), measure::ORIGIN, false, false, to);
        path.close();
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, surround);
    }
}

/// The bar over both the navigation and the work.
pub(crate) fn top_bar(
    rocket: AnyElement,
    project: Option<AnyElement>,
    tools: Vec<AnyElement>,
    find: AnyElement,
    cx: &App,
) -> impl IntoElement {
    let has_project = project.is_some();
    div()
        .id("top-bar")
        .test_support()
        .flex()
        .flex_none()
        .items_center()
        .h(measure::BAR)
        .pr(INSET)
        .child(
            div()
                .flex()
                .flex_none()
                .w(measure::BAR)
                .justify_center()
                .child(rocket),
        )
        .children(project.map(|project| {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .relative()
                .items_center()
                .child(
                    div()
                        .id("project-divider")
                        .test_support()
                        .absolute()
                        .left_0()
                        .top(measure::centred(measure::BAR, measure::AXIS_TICK))
                        .w(measure::EDGE)
                        .h(measure::AXIS_TICK)
                        .bg(hsla(palette(cx).edge)),
                )
                .child(div().flex().min_w_0().pl(INSET).child(project))
        }))
        .when(!has_project, |bar| bar.child(div().flex_1().min_w_0()))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(INSET)
                .mr(INSET)
                .children(tools),
        )
        .child(find)
}

/// The screens inside one place, as words. The current one has a surface.
pub fn tabs(name: &'static str, places: Vec<Place>, window: &Window, cx: &App) -> impl IntoElement {
    if places.len() > 1 && super::is_low(window, cx) && super::is_narrow(window, cx) {
        let current = places.iter().position(|place| place.current);
        let options = places
            .iter()
            .map(|place| super::Pick {
                label: place.title.into(),
                refused: None,
            })
            .collect();
        return super::menu::pick_on_edge(
            "screen-views",
            name,
            options,
            current,
            move |index, window, cx| {
                if let Some(place) = places.get(index) {
                    (place.on_select)(window, cx);
                }
            },
        )
        .into_any_element();
    }
    let stop = stop(&places, window);
    let walk = walk(&places, Orientation::Horizontal);
    let places = places.into_iter().enumerate().map(move |(index, place)| {
        let on_select = place.on_select;
        super::tab::tab(
            place.title,
            place.current,
            &place.focus.tab_index(0).tab_stop(index == stop),
            super::TabSpace::Standard,
            cx,
        )
        .on_click(move |_, window, cx| on_select(window, cx))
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
        .gap_x(super::measure::XL)
        .gap_y(super::measure::XS)
        .children(places)
        .into_any_element()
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
        super::button_of(
            self.id,
            self.label,
            super::ButtonKind::Main,
            super::ButtonState::available(self.enabled, frame::ACTION_UNAVAILABLE),
            move |_, window, cx| on_click(window, cx),
        )
        .stretch()
    }
}

/// A screen's heading, filters and main action, inside the work surface.
pub fn heading(
    title: impl Into<SharedString>,
    place: Vec<AnyElement>,
    (tools, action): (Option<AnyElement>, Option<MainAction>),
) -> impl IntoElement {
    div()
        .id("page-heading")
        .test_support()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(measure::SM)
        .min_h(measure::BAR_BUTTON)
        .child(
            div()
                .flex_none()
                // Give spare width to the title when the action shares its line.
                // An action on a line of its own can then fill that line.
                .flex_grow(measure::HEADING_GROW)
                .min_w_0()
                .max_w_full()
                .child(super::title(title)),
        )
        .children(place)
        .children(tools)
        .children(action.map(|action| {
            div()
                .flex_none()
                .flex_grow_1()
                .min_w_0()
                .child(action.render())
        }))
}

pub(crate) fn find_button(
    compact: bool,
    focus: &FocusHandle,
    window: &Window,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> FrameControl {
    use crate::model::text::frame;
    let name = SharedString::from(frame::FIND);
    let button = frame_button("find-or-do", name.clone(), focus, on_click, cx)
        .text_color(cx.theme().muted_foreground);
    let button = frame_outline(button, hsla(palette(cx).edge), focus, window, cx);
    if compact {
        button
            .w(measure::BAR_BUTTON)
            .child(rail_center(
                frame_icon(super::Icon::Search, measure::ICON, cx),
                measure::ICON,
            ))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(window, cx)
            })
    } else {
        let platform = cx.platform_info();
        let hint = match (platform.is_mac(), platform.target) {
            (true, PlatformTarget::Web) => frame::FIND_MAC_WEB,
            (true, _) => frame::FIND_MAC,
            (false, _) => frame::FIND_OTHER,
        };
        button
            .w(measure::SIDEBAR)
            .justify_between()
            .pl(measure::MD)
            .pr(measure::SM)
            .text_size(measure::DETAIL)
            .child(frame::FIND)
            .child(
                div()
                    .text_size(measure::HINT)
                    .px(measure::XS)
                    .border_1()
                    .border_color(hsla(palette(cx).edge))
                    .rounded(measure::CONTROL_CORNER)
                    .child(hint),
            )
    }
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
