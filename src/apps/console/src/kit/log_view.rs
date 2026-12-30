//! The log surface used by a service and by a whole project.

use super::measure;
use std::ops::Range;

use gpui_kit::{
    base::A11yDisabledExt as _, component::StyledExt as _, div, list, prelude::FluentBuilder as _,
    AnyElement, App, Div, ElementId, FocusHandle, FollowMode, HighlightStyle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ListAlignment, ListOffset, ListState,
    ParentElement as _, Pixels, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledText, TestSupportExt as _, UnderlineStyle, Window,
};

use crate::model::text::{FOLLOW_LOGS, LOG_TIME_UNAVAILABLE, PAUSE_FOLLOWING_LOGS, PAUSE_LOGS};

use super::{action_sized, colors, focus_frame, scrollbar, scrolling_gestures, theme};

pub(crate) fn service_lines(cx: &App) -> ListState {
    ListState::new(0, ListAlignment::Top, measure::LOG_OVERSCAN)
        .with_uniform_item_height(measure::LOG_FIRST_ESTIMATE.to_pixels(measure::rem_size(cx)))
}

pub(crate) fn reset_service_lines(lines: &ListState, count: usize, cx: &App) {
    lines.reset_with_uniform_height(
        count,
        measure::LOG_LATER_ESTIMATE.to_pixels(measure::rem_size(cx)),
    );
}

pub(crate) fn result_notice(id: ElementId, text: String, cx: &App) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::ListItem)
        .aria_label(text.clone())
        .w_full()
        .py(measure::XS)
        .pr(measure::LOG_MESSAGE_INSET)
        .text_color(colors(cx).quiet)
        .child(text)
}

pub(crate) fn new_lines_face(title: String) -> Div {
    div().px(measure::SM).py(measure::XS).child(title)
}

/// Starts a log at its newest line and keeps nearby rows ready to display.
pub(crate) fn list_state() -> ListState {
    let list = ListState::new(0, ListAlignment::Top, measure::LOG_OVERSCAN);
    list.set_follow_mode(FollowMode::Tail);
    list
}

/// A log with what stands above and below it.
pub fn frame(compact: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .gap(measure::MD)
        .text_size(measure::DETAIL)
        .line_height(if compact {
            measure::BODY
        } else {
            measure::LOG_LINE
        })
}

/// The same on the page of a project, which has a heading and more filters
/// above it. A short window leaves that room to the lines.
pub fn page_frame(compact: bool) -> Div {
    frame(compact)
        .gap(measure::SM)
        .when(compact, |frame| frame.gap(measure::LOG_FRAME_COMPACT_GAP))
}

pub fn toolbar(
    compact: bool,
    search: impl IntoElement,
    actions: impl IntoIterator<Item = AnyElement>,
    filters: impl IntoIterator<Item = AnyElement>,
) -> impl IntoElement {
    let space = if compact { measure::XS } else { measure::SM };
    div()
        .id("log-controls")
        .test_support()
        .min_h(measure::BAR_BUTTON)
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

/// A search and one menu leave more of a short window for the lines.
pub(crate) fn compact_toolbar(
    search: impl IntoElement,
    copy: Option<AnyElement>,
    choices: impl IntoElement,
) -> impl IntoElement {
    div()
        .id("log-controls")
        .test_support()
        .flex()
        .flex_none()
        .min_h(measure::BAR_BUTTON)
        .items_center()
        .gap(measure::XS)
        .child(div().flex_1().min_w_0().child(search))
        .children(copy)
        .child(choices)
}

/// Switches to one menu when the width of the log surface runs out.
pub(crate) fn watch_toolbar_width(
    narrow: bool,
    on_change: impl Fn(bool, &mut App) + 'static,
) -> impl IntoElement {
    gpui_kit::canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let now_narrow = super::in_points(bounds.size.width, cx) < measure::LOG_TOOLBAR_WIDE;
            if narrow != now_narrow {
                window.defer(cx, move |_, cx| on_change(now_narrow, cx));
            }
        },
    )
    .absolute()
    .inset_0()
}

pub(crate) fn filter_item(choice: AnyElement) -> impl IntoElement {
    div().min_w_0().max_w_full().child(choice)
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

pub fn scroll_key(state: &ListState, event: &KeyDownEvent, align_lines: bool) -> bool {
    let step = measure::LOG_KEY_STEP;
    let page = (state.viewport_bounds().size.height - step).max(step);
    match event.keystroke.key.as_str() {
        "up" => scroll_step(state, -step, align_lines),
        "down" => scroll_step(state, step, align_lines),
        "pageup" => state.scroll_by(-page),
        "pagedown" => state.scroll_by(page),
        "home" => state.scroll_to(ListOffset::default()),
        "end" => state.set_follow_mode(FollowMode::Tail),
        _ => return false,
    }
    true
}

fn scroll_step(state: &ListState, by: Pixels, align_lines: bool) {
    if align_lines && by > measure::ORIGIN && state.is_following_tail() {
        return;
    }
    let from = state.logical_scroll_top();
    state.scroll_by(by);
    if align_lines {
        let to = state.logical_scroll_top();
        if let Some(line) = state.bounds_for_item(to.item_ix) {
            let rest = to_line_start(
                from,
                to,
                by,
                line.size.height,
                state.viewport_bounds().size.height,
            );
            state.scroll_by(rest);
        }
    }
}

pub struct Line {
    pub id: ElementId,
    pub label: String,
    pub time: String,
    pub service: Option<SharedString>,
    pub copy: Option<u64>,
    pub error_hint: Option<&'static str>,
    pub source: Vec<String>,
    pub text: SharedString,
    pub matches: Vec<Range<usize>>,
    pub error: bool,
}

impl Line {
    pub fn render(self, compact: bool, cx: &App) -> AnyElement {
        let text = message(&self.text, &self.matches, compact, cx);
        let quiet = colors(cx).quiet;
        let time = div()
            .id("log-time")
            .test_support()
            .flex_none()
            .min_w(measure::LOG_TIME)
            .whitespace_nowrap()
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
                        .w(measure::FIELD_NAME)
                        .truncate()
                        .font_semibold()
                        .child(service),
                )
                .into_any_element()
        } else {
            time.into_any_element()
        };
        let copy = self.copy.map(|copy| {
            div()
                .id("log-copy-tag")
                .test_support()
                .flex_none()
                .min_w(measure::ICON)
                .px(measure::XS)
                .rounded(measure::CONTROL_CORNER)
                .bg(super::look::hsla(super::palette(cx).tile))
                .text_color(quiet)
                .text_center()
                .child(copy.to_string())
        });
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
            .when_some(self.error_hint, |row, hint| {
                row.tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(hint).build(window, cx)
                })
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
                    .flex()
                    .items_start()
                    .gap(measure::SM)
                    .children(copy)
                    .children(self.source.into_iter().map(|part| {
                        div()
                            .id("log-source")
                            .test_support()
                            .min_w_0()
                            .max_w(gpui_kit::relative(0.30))
                            .truncate()
                            .text_color(quiet)
                            .child(part)
                    }))
                    .child(text),
            )
            .into_any_element()
    }
}

/// Keep spaces with the word they follow, so a soft wrap has no indent.
fn message(text: &str, matches: &[Range<usize>], compact: bool, cx: &App) -> impl IntoElement {
    let style = HighlightStyle {
        underline: Some(UnderlineStyle {
            thickness: measure::STROKE,
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut at = 0;
    let lines = text.split('\n').map(|line| {
        let mut words = div().flex().flex_wrap().min_w_0().min_h(if compact {
            measure::BODY
        } else {
            measure::LOG_LINE
        });
        for word in line.split_inclusive(' ') {
            let start = at;
            at += word.len();
            let trimmed = word.trim_end_matches(' ');
            let space = word.len() != trimmed.len();
            let end = start + trimmed.len();
            let marks = matches.iter().filter_map(|range| {
                let first = range.start.max(start);
                let last = range.end.min(end);
                (first < last).then(|| (first - start..last - start, style))
            });
            let text =
                StyledText::new(SharedString::from(trimmed.to_owned())).with_highlights(marks);
            words = words.child(
                div()
                    .id(("log-word", start))
                    .test_support()
                    .max_w_full()
                    .whitespace_normal()
                    .when(space, |word| word.pr(measure::LOG_SPACE))
                    .child(text),
            );
        }
        at += 1;
        words
    });
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .font_family(theme::mono(cx))
        .children(lines)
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
    latest: Option<String>,
}

impl Notices {
    pub(crate) fn inline_len(&self) -> usize {
        self.inline
    }

    pub(crate) fn words(&self) -> &[String] {
        &self.words
    }

    pub(crate) fn latest_while_following(&self, list: &ListState) -> Option<&str> {
        (self.inline > 3 && list.is_following_tail())
            .then_some(self.latest.as_deref())
            .flatten()
    }

    pub(crate) fn update(&mut self, words: Vec<String>, little_room: bool, list: &ListState) {
        if self.words != words {
            self.latest = words
                .iter()
                .rev()
                .find(|word| !self.words.contains(word))
                .cloned()
                .or_else(|| self.latest.take().filter(|note| words.contains(note)))
                .or_else(|| words.last().cloned());
        }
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

/// How much further a step goes to end where a line starts: at the furthest
/// start that it passed or, when it passed none, at the next one if that is
/// near. In a low view with large text no line would be whole otherwise. A long
/// line is read part by part. `line` is the height of the line at `to`.
fn to_line_start(
    from: ListOffset,
    to: ListOffset,
    by: Pixels,
    line: Pixels,
    view: Pixels,
) -> Pixels {
    let hidden = to.offset_in_item;
    if hidden == measure::ORIGIN {
        return hidden;
    }
    let up = by < measure::ORIGIN;
    let next = to.item_ix + 1;
    let (passed, back, on) = if up {
        let passed =
            next < from.item_ix || (next == from.item_ix && from.offset_in_item > measure::ORIGIN);
        (passed, line - hidden, -hidden)
    } else {
        (to.item_ix > from.item_ix, -hidden, line - hidden)
    };
    if passed {
        back
    } else if on.abs() < by.abs() && (by + on).abs() <= view {
        on
    } else {
        measure::ORIGIN
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        px, test::TestWindowExt as _, AppContext as _, Context, Render, TestAppContext,
    };

    struct WrappedMessage;

    impl Render for WrappedMessage {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(90.))
                .flex()
                .child(message("Connection released", &[], true, cx))
        }
    }

    #[gpui_kit::test]
    async fn a_wrapped_log_message_keeps_its_left_edge(cx: &mut TestAppContext) {
        let (window, _) = cx
            .update(|cx| {
                crate::kit::init(cx);
                gpui_kit::open_window(crate::window_options(), cx, |_, cx| {
                    cx.new(|_| WrappedMessage)
                })
            })
            .await
            .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let first = window.find(("log-word", 0_usize)).bounds();
            let next = window.find(("log-word", 11_usize)).bounds();
            assert!(next.top() >= first.bottom() - px(1.));
            assert_eq!(first.left(), next.left());
        })
        .unwrap();
    }

    /// Where a step ends in a list of lines that are all this high.
    fn step(from: f32, by: f32, line: f32, view: f32) -> f32 {
        let at = |place: f32| ListOffset {
            item_ix: (place / line).floor() as usize,
            offset_in_item: px(place.rem_euclid(line)),
        };
        let to = (from + by).max(0.);
        to + f32::from(to_line_start(at(from), at(to), px(by), px(line), px(view)))
    }

    #[test]
    fn a_step_in_a_log_ends_where_a_line_starts() {
        // Several short lines in a step: the furthest that it passes.
        assert_eq!(step(100., -36., 20., 300.), 80.);
        assert_eq!(step(100., 36., 20., 300.), 120.);
        assert_eq!(step(110., -36., 20., 300.), 80.);
        assert_eq!(step(100., -36., 18., 300.), 72.);
        // Large text in a low view. The line that was cut off comes first.
        assert_eq!(step(130.5, -36., 60., 109.5), 120.);
        assert_eq!(step(120., -36., 60., 109.5), 60.);
        assert_eq!(step(178.5, -36., 60., 61.5), 120.);
        assert_eq!(step(60., 36., 60., 61.5), 120.);
        assert_eq!(step(10., -36., 60., 61.5), 0.);
    }

    #[test]
    fn a_step_never_skips_a_part_of_a_long_line() {
        assert_eq!(step(500., -36., 400., 100.), 464.);
        assert_eq!(step(500., 36., 400., 100.), 536.);
        // Its start and its end are in reach again.
        assert_eq!(step(450., -36., 400., 100.), 400.);
        assert_eq!(step(740., 36., 400., 100.), 800.);
    }
}
