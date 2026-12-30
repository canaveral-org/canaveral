//! The log surface used by a service and by a whole project.

use super::measure;
use std::ops::Range;

use gpui_kit::{
    base::A11yDisabledExt as _, component::StyledExt as _, div, list, prelude::FluentBuilder as _,
    AnyElement, App, Div, ElementId, FocusHandle, FollowMode, HighlightStyle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ListOffset, ListState, ParentElement as _,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, StyledText,
    TestSupportExt as _, UnderlineStyle, Window,
};

use crate::model::text::{FOLLOW_LOGS, LOG_TIME_UNAVAILABLE, PAUSE_FOLLOWING_LOGS, PAUSE_LOGS};

use super::{action_sized, colors, focus_frame, scrollbar, scrolling_gestures, theme};

pub fn frame(compact: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .gap(measure::SM)
        .when(compact, |frame| frame.gap(measure::LOG_FRAME_COMPACT_GAP))
        .text_size(measure::DETAIL)
        .line_height(if compact {
            measure::BODY
        } else {
            measure::LOG_LINE
        })
}

pub fn toolbar(
    compact: bool,
    search: impl IntoElement,
    actions: impl IntoIterator<Item = AnyElement>,
    filters: impl IntoIterator<Item = AnyElement>,
) -> impl IntoElement {
    let space = if compact { measure::XS } else { measure::SM };
    div()
        .flex()
        .items_center()
        .flex_wrap()
        .gap(space)
        .when(compact, |toolbar| {
            toolbar.gap_y(measure::LOG_TOOLBAR_COMPACT_GAP)
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .flex_grow(1.)
                .flex_shrink(1.)
                .flex_basis(measure::LOG_SEARCH)
                .min_w_0()
                .items_center()
                .gap(space)
                .when(compact, |controls| {
                    controls.gap_y(measure::LOG_TOOLBAR_COMPACT_GAP)
                })
                .child(
                    div()
                        .flex_1()
                        .flex_basis(measure::LOG_FILTER)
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
                .gap(measure::XS)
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
        .role(Role::List)
        .aria_label(name.1)
        .on_key_down(key)
        .flex_1()
        .min_h_0()
        .min_w_0()
        .child(focus_frame(body, focus, window, cx))
        .track_control_focus(focus)
}

pub fn scroll_key(state: &ListState, event: &KeyDownEvent) -> bool {
    let step = measure::LOG_KEY_STEP;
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
                        thickness: measure::STROKE,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
        });
        let text = StyledText::new(self.text).with_highlights(marks);
        let quiet = colors(cx).quiet;
        let time = div()
            .id("log-time")
            .test_support()
            .flex_none()
            .w(measure::LOG_TIME)
            .truncate()
            .text_color(quiet)
            .child(self.time);
        let can_stack = self.service.is_some();
        let header = if let Some(service) = self.service {
            div()
                .flex()
                .flex_none()
                .gap(measure::SM)
                .max_w_full()
                .child(time)
                .child(
                    div()
                        .id("log-service")
                        .test_support()
                        .min_w_0()
                        .w(if compact {
                            measure::LOG_SERVICE
                        } else {
                            measure::FIELD_NAME
                        })
                        .truncate()
                        .font_semibold()
                        .child(service),
                )
                .into_any_element()
        } else {
            time.into_any_element()
        };
        div()
            .id(self.id)
            .test_support()
            .role(Role::ListItem)
            .aria_label(self.label)
            .flex()
            .items_start()
            .min_w_0()
            .w_full()
            .gap(measure::SM)
            .when(can_stack, |row| row.flex_wrap().gap_y(measure::XXS))
            .border_l_2()
            .border_color(if self.error {
                super::mark::color(crate::model::look::Tone::Danger, cx)
            } else {
                gpui_kit::transparent_black()
            })
            .pl(measure::DENSE_INSET)
            .pr(if can_stack {
                measure::LOG_MESSAGE_INSET
            } else {
                measure::BODY
            })
            .py(if compact { measure::XXS } else { measure::XS })
            .text_color(colors(cx).ink)
            .child(header)
            .child(
                div()
                    .id("log-text")
                    .test_support()
                    .flex_1()
                    .when(can_stack, |body| body.flex_basis(measure::LOG_BODY_MIN))
                    .min_w_0()
                    .children((!self.source.is_empty()).then(|| {
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x(measure::SM)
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
    let line = || div().h(measure::EDGE).bg(edge);
    div()
        .id(id)
        .test_support()
        .role(Role::ListItem)
        .aria_label(label.unwrap_or_else(|| text.clone()))
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(measure::SM)
        .py(measure::DASH_SPACE)
        .pr(measure::LOG_NOTICE_INSET)
        .text_color(colors(cx).quiet)
        .children(divider.then(|| line().w(measure::LOG_DIVIDER_START).flex_none()))
        .child(div().min_w_0().whitespace_normal().child(text))
        .children(divider.then(|| {
            line()
                .id("log-notice-rule")
                .test_support()
                .flex_1()
                .min_w(measure::LOG_DIVIDER_END)
        }))
        .into_any_element()
}

/// A few notices can stay put above the log. When space is tight, they scroll
/// before its output and leave the viewport for reading the lines.
#[derive(Default)]
pub(crate) struct Notices {
    words: Vec<String>,
    inline: usize,
}

impl Notices {
    pub(crate) fn inline_len(&self) -> usize {
        self.inline
    }

    pub(crate) fn words(&self) -> &[String] {
        &self.words
    }

    pub(crate) fn update(&mut self, words: Vec<String>, little_room: bool, list: &ListState) {
        let inline = if little_room || words.len() > 3 {
            words.len()
        } else {
            0
        };
        if self.inline != inline {
            let following = list.is_following_tail();
            list.splice(0..self.inline, inline);
            if following {
                list.set_follow_mode(FollowMode::Tail);
            }
        } else if inline != 0 && self.words != words {
            list.remeasure_items(0..inline);
        }
        self.words = words;
        self.inline = inline;
    }

    pub(crate) fn above(&self, cx: &App) -> impl IntoElement {
        notices(&self.words[self.inline..], cx)
    }

    pub(crate) fn row(&self, index: usize, cx: &App) -> AnyElement {
        notice(
            ("log-note", index),
            self.words[index].clone(),
            None,
            false,
            cx,
        )
    }
}

/// A stack of notices already selected for the room above the output.
pub(crate) fn notices(notes: &[String], cx: &App) -> impl IntoElement {
    div()
        .w_full()
        .min_w_0()
        .flex_none()
        .text_color(colors(cx).quiet)
        .children(notes.iter().enumerate().map(|(index, note)| {
            super::spoken(
                ("log-note", index),
                note.clone(),
                div().whitespace_normal().child(note.clone()),
            )
        }))
}
