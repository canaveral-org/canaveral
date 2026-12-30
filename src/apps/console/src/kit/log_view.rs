//! The log surface used by a service and by a whole project.

use std::ops::Range;

use gpui_kit::{
    component::StyledExt as _, div, list, px, AnyElement, App, Div, ElementId, FocusHandle,
    FollowMode, HighlightStyle, InteractiveElement as _, IntoElement, KeyDownEvent, ListOffset,
    ListState, ParentElement as _, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledText, TestSupportExt as _, UnderlineStyle, Window,
};

use crate::model::text::{FOLLOW_LOGS, LOG_TIME_UNAVAILABLE, PAUSE_FOLLOWING_LOGS, PAUSE_LOGS};

use super::{action_sized, colors, focus_frame, points, scrollbar, scrolling_gestures, theme};

pub fn frame(compact: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .gap(points(if compact { 4. } else { 8. }))
        .text_size(points(13.))
        .line_height(points(if compact { 14. } else { 17. }))
}

pub fn toolbar(
    compact: bool,
    search: impl IntoElement,
    actions: impl IntoIterator<Item = AnyElement>,
    filters: impl IntoIterator<Item = AnyElement>,
) -> impl IntoElement {
    let space = points(if compact { 4. } else { 8. });
    div()
        .flex()
        .items_center()
        .flex_wrap()
        .gap(space)
        .child(
            div()
                .flex()
                .flex_wrap()
                .flex_grow(1.)
                .flex_shrink(1.)
                .flex_basis(points(280.))
                .min_w_0()
                .items_center()
                .gap(space)
                .child(
                    div()
                        .flex_1()
                        .flex_basis(points(110.))
                        .min_w_0()
                        .child(search),
                )
                .children(actions),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .max_w_full()
                .items_center()
                .gap(points(4.))
                .children(filters),
        )
}

pub fn clock(millis: Option<u64>, zone: &jiff::tz::TimeZone) -> String {
    millis
        .and_then(|millis| i64::try_from(millis).ok())
        .and_then(|millis| jiff::Timestamp::from_millisecond(millis).ok())
        .map_or_else(
            || LOG_TIME_UNAVAILABLE.into(),
            |time| time.to_zoned(zone.clone()).strftime("%H:%M:%S").to_string(),
        )
}

pub fn follow(state: &ListState, compact: bool) -> impl IntoElement {
    let following = state.is_following_tail();
    let label = if following {
        PAUSE_FOLLOWING_LOGS
    } else {
        FOLLOW_LOGS
    };
    let state = state.clone();
    let visible = if following && compact {
        PAUSE_LOGS
    } else {
        label
    };
    action_sized(
        "follow-logs",
        visible,
        Some(label.into()),
        true,
        compact,
        move |_, window, _| {
            state.set_follow_mode(if following {
                FollowMode::Normal
            } else {
                FollowMode::Tail
            });
            window.refresh();
        },
    )
}

pub fn lines(
    name: (&'static str, &'static str),
    state: &ListState,
    focus: &FocusHandle,
    row: impl FnMut(usize, &mut Window, &mut App) -> AnyElement + 'static,
    key: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let body = div()
        .size_full()
        .child(scrolling_gestures(
            "log-scroll-gestures",
            state,
            list(state.clone(), row).size_full(),
        ))
        .child(scrollbar("log-scrollbar", state));
    div()
        .id(name.0)
        .test_support()
        .track_focus(focus)
        .role(Role::List)
        .aria_label(name.1)
        .on_key_down(key)
        .flex_1()
        .min_h_0()
        .min_w_0()
        .child(focus_frame(body, focus, window, cx))
}

pub fn scroll_key(state: &ListState, event: &KeyDownEvent) -> bool {
    let step = px(36.);
    let page = (state.viewport_bounds().size.height - step).max(step);
    match event.keystroke.key.as_str() {
        "up" => state.scroll_by(-step),
        "down" => state.scroll_by(step),
        "pageup" => state.scroll_by(-page),
        "pagedown" => state.scroll_by(page),
        "home" => state.scroll_to(ListOffset::default()),
        "end" => state.set_follow_mode(FollowMode::Tail),
        _ => return false,
    }
    true
}

pub struct Line {
    pub id: ElementId,
    pub label: String,
    pub time: String,
    pub service: Option<SharedString>,
    pub source: Vec<String>,
    pub text: SharedString,
    pub matches: Vec<Range<usize>>,
    pub error: bool,
}

impl Line {
    pub fn render(self, compact: bool, cx: &App) -> AnyElement {
        let marks = self.matches.into_iter().map(|range| {
            (
                range,
                HighlightStyle {
                    underline: Some(UnderlineStyle {
                        thickness: px(1.5),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
        });
        let text = StyledText::new(self.text).with_highlights(marks);
        let quiet = colors(cx).quiet;
        div()
            .id(self.id)
            .test_support()
            .role(Role::ListItem)
            .aria_label(self.label)
            .flex()
            .items_start()
            .min_w_0()
            .w_full()
            .gap_2()
            .border_l_2()
            .border_color(if self.error {
                super::mark::color(crate::model::look::Tone::Danger, cx)
            } else {
                gpui_kit::transparent_black()
            })
            .pl(points(6.))
            .pr(points(14.))
            .py(points(if compact { 2. } else { 4. }))
            .text_color(colors(cx).ink)
            .child(
                div()
                    .id("log-time")
                    .test_support()
                    .flex_none()
                    .w(points(78.))
                    .truncate()
                    .text_color(quiet)
                    .child(self.time),
            )
            .children(self.service.map(|service| {
                div()
                    .id("log-service")
                    .test_support()
                    .flex_none()
                    .w(points(if compact { 80. } else { 128. }))
                    .truncate()
                    .font_semibold()
                    .child(service)
            }))
            .child(
                div()
                    .id("log-text")
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .children((!self.source.is_empty()).then(|| {
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x(points(8.))
                            .text_color(quiet)
                            .children(
                                self.source
                                    .into_iter()
                                    .map(|part| div().min_w_0().child(part)),
                            )
                    }))
                    .child(
                        div()
                            .whitespace_normal()
                            .font_family(theme::mono(cx))
                            .child(text),
                    ),
            )
            .into_any_element()
    }
}

/// A gap, restart or read notice in the same list as the output.
pub fn notice(
    id: impl Into<ElementId>,
    text: String,
    label: Option<String>,
    divider: bool,
    cx: &App,
) -> AnyElement {
    let edge = super::look::hsla(super::palette(cx).edge);
    let line = || div().h(px(1.)).bg(edge);
    div()
        .id(id)
        .test_support()
        .role(Role::ListItem)
        .aria_label(label.unwrap_or_else(|| text.clone()))
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(points(8.))
        .py(px(4.))
        .pr(px(14.))
        .text_color(colors(cx).quiet)
        .children(divider.then(|| line().w(px(10.)).flex_none()))
        .child(div().min_w_0().whitespace_normal().child(text))
        .children(divider.then(|| {
            line()
                .id("log-notice-rule")
                .test_support()
                .flex_1()
                .min_w(px(12.))
        }))
        .into_any_element()
}

/// A few notices above the log, where they stay in sight while it follows output.
pub(crate) fn notices(notes: &[String], cx: &App) -> impl IntoElement {
    div()
        .w_full()
        .min_w_0()
        .flex_none()
        .text_color(colors(cx).quiet)
        .children(notes.iter().take(3).enumerate().map(|(index, note)| {
            super::spoken(
                ("log-note", index),
                note.clone(),
                div().whitespace_normal().child(note.clone()),
            )
        }))
}
