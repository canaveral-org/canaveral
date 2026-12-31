//! Text and the live states of content.

use super::{button, measure, problem};
use std::time::{SystemTime, UNIX_EPOCH};

/// A state that sums up a group, and the known counts beneath it.
pub fn health_heading(
    tone: crate::model::look::Tone,
    title: String,
    counts: String,
    cx: &App,
) -> impl IntoElement {
    let spoken = format!("{title}. {counts}");
    let head = super::column("health-summary", super::Gap::Small)
        .child(
            super::line("health-title", super::Gap::Related)
                .child(super::mark::mark(tone, measure::HEALTH_MARK))
                .child(
                    div()
                        .text_size(measure::PAGE_TITLE)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(title),
                ),
        )
        .children((!counts.is_empty()).then(|| super::quiet(counts, cx)));
    super::spoken("headline", spoken, head)
}

/// Says what was looked for and offers to clear the search.
pub fn nothing_found(
    id: &'static str,
    words: String,
    clear: Option<gpui_kit::AnyElement>,
    cx: &App,
) -> impl IntoElement {
    super::column(id, super::Gap::Related)
        .child(paragraphs("query", vec![words], cx))
        .children(clear)
}

/// A short qualifier beside the thing it describes.
pub fn badge(id: &'static str, text: &'static str, cx: &App) -> impl IntoElement {
    div().id(id).flex().child(
        div()
            .px(measure::XS)
            .rounded(measure::CONTROL_CORNER)
            .border_1()
            .border_color(super::card::edge(cx))
            .text_size(measure::DETAIL)
            .text_color(super::colors(cx).quiet)
            .child(text),
    )
}
use crate::model::{
    errors, format,
    live::LiveState,
    text::{TRY_AGAIN, frame},
};
use gpui_kit::{
    App, ClickEvent, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    RenderOnce, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{ActiveTheme as _, label::Label},
    div,
    prelude::FluentBuilder as _,
};

/// Paragraphs of text. The first one leads and the rest support it.
pub fn paragraphs(id: &'static str, texts: Vec<String>, cx: &App) -> impl IntoElement {
    let texts = texts.into_iter().enumerate().map(|(index, text)| {
        // Without its own id a label is dropped from what is read out.
        let label = Label::new(text).id(index);
        if index == 0 {
            label
        } else {
            label.text_color(cx.theme().muted_foreground)
        }
    });
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(measure::XS)
        .max_w(measure::PARAGRAPH)
        .text_size(measure::BODY)
        .children(texts)
}

/// What a screen shows for data it reads, in every state but
/// [`LiveState::Loaded`], which `loaded` draws. A screen shows its own
/// signed-out form, with [`signed_out`], before it gets here.
pub struct LiveText {
    /// Said while the read is on its way, such as "Loading organisations…".
    pub loading: &'static str,
    /// Said when the API answered with nothing to show.
    pub empty: Vec<String>,
}

/// The states of data that a screen reads. `id` names this part of the
/// screen, so two of them can sit on one screen. A failed read offers Try
/// again, which calls `reload`.
pub fn live<T>(
    id: &'static str,
    state: &LiveState<T>,
    text: LiveText,
    reload: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    loaded: impl FnOnce(&T) -> gpui_kit::AnyElement,
    cx: &App,
) -> impl IntoElement {
    let content = match state {
        // Signed out only until the read starts: the screen says the rest.
        LiveState::SignedOut | LiveState::Loading => {
            paragraphs("loading", vec![text.loading.into()], cx).into_any_element()
        }
        LiveState::Empty => paragraphs("empty", text.empty, cx).into_any_element(),
        LiveState::Failed(wording) => div()
            .flex()
            .flex_col()
            .gap(measure::MD)
            .child(problem("failed", wording, cx))
            .child(button("reload", TRY_AGAIN, reload))
            .into_any_element(),
        LiveState::Loaded(value) => loaded(value),
    };
    div().id(id).test_support().child(content)
}

/// What a screen that reads from the API shows while nobody is signed in:
/// why, and Try again when connecting again could help.
pub fn signed_out(
    texts: Vec<String>,
    action: Option<&'static str>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(measure::LG)
        .child(paragraphs("unavailable", texts, cx))
        .when_some(action, move |this, label| {
            this.child(button("try-again", label, on_click))
        })
}

/// A compact note inside the canvas change bar.
pub fn note(id: &'static str, texts: Vec<String>, cx: &App) -> impl IntoElement {
    div()
        .id(id)
        .p(measure::MD)
        .rounded(measure::CARD_CORNER)
        .bg(cx.theme().muted)
        .child(note_in_card("text", texts, cx))
}

/// A note on a page, with its own edge and a mark to the left of the text.
pub fn page_note(id: &'static str, texts: Vec<String>, cx: &App) -> impl IntoElement {
    super::card(
        id,
        texts.join(" "),
        None,
        vec![
            super::line("page-note", super::Gap::Small)
                .flex_nowrap()
                .items_start()
                .child(super::mark::mark(
                    crate::model::look::Tone::Idle,
                    measure::STATUS_MARK,
                ))
                .child(div().min_w_0().child(note_in_card("text", texts, cx)))
                .into_any_element(),
        ],
    )
}

/// A note within an existing card shares the left line of its contents.
pub fn note_in_card(id: &'static str, texts: Vec<String>, cx: &App) -> impl IntoElement {
    paragraphs(id, texts, cx)
}

/// What a destructive confirmation names, and the consequences of agreeing.
pub(crate) struct Removal {
    pub name: String,
    pub lost: String,
    pub kept: Option<&'static str>,
}

impl Removal {
    pub(crate) const FIELD: &'static str = "Type the name to confirm";

    pub(crate) fn confirmed(name: &str, typed: &str) -> Result<(), errors::Wording> {
        (typed.trim() == name)
            .then_some(())
            .ok_or(errors::REMOVAL_NAME_DIFFERS)
    }

    pub(crate) fn words(self) -> Vec<String> {
        std::iter::once(self.name)
            .chain(Self::consequences(&self.lost, self.kept))
            .collect()
    }

    pub(crate) fn consequences(lost: &str, kept: Option<&str>) -> impl Iterator<Item = String> {
        std::iter::once(format!("Lost. {lost}")).chain(kept.map(|kept| format!("Kept. {kept}")))
    }
}

/// A brief time with its exact date on hover and for a screen reader.
pub fn time_label(id: impl Into<ElementId>, when: u64, now: u64, cx: &App) -> impl IntoElement {
    time_words(id, format::recent(when, now), format::moment(when), cx)
}

fn time_words(id: impl Into<ElementId>, text: String, exact: String, cx: &App) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(exact.clone())
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(exact.clone()).build(window, cx)
        })
        .child(super::quiet(text, cx))
}

/// Last successful read, during a new read or after a temporary failure.
pub fn retained_read(
    id: &'static str,
    at: SystemTime,
    failed: Option<&errors::Wording>,
    retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    RetainedRead {
        id,
        at,
        failed: failed.cloned(),
        retry,
    }
}

#[derive(IntoElement)]
struct RetainedRead<F: Fn(&ClickEvent, &mut Window, &mut App) + 'static> {
    id: &'static str,
    at: SystemTime,
    failed: Option<errors::Wording>,
    retry: F,
}

#[derive(Default)]
struct RetainedAnnouncement {
    at: Option<SystemTime>,
    words: SharedString,
}

impl RetainedAnnouncement {
    fn update(&mut self, at: SystemTime, exact: &str, failed: Option<&errors::Wording>) {
        if self.at != Some(at) {
            self.at = Some(at);
            self.words = exact.to_owned().into();
        }
        // A retry has no failure text. Keep the last announcement across it.
        if let Some(failed) = failed {
            let words = format!("{exact} {} {}", failed.what, failed.then);
            if self.words.as_ref() != words {
                self.words = words.into();
            }
        }
    }
}

impl<F: Fn(&ClickEvent, &mut Window, &mut App) + 'static> RenderOnce for RetainedRead<F> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let seconds = self
            .at
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let text = frame::read_at(&format::clock(seconds));
        let exact = frame::last_read(&format::moment(seconds));
        let announcement =
            window.use_keyed_state(self.id, cx, |_, _| RetainedAnnouncement::default());
        let said = announcement.update(cx, |announcement, _| {
            announcement.update(self.at, &exact, self.failed.as_ref());
            announcement.words.clone()
        });
        super::line(self.id, super::Gap::Related)
            .child(time_words("retained-time", text, exact, cx))
            .when_some(self.failed, |line, failed| {
                line.child(super::quiet_line(
                    "retained-failure",
                    failed.what.into_owned(),
                    cx,
                ))
                .child(super::button_of(
                    "retained-retry",
                    TRY_AGAIN,
                    super::ButtonKind::Quiet,
                    super::ButtonState::Ready,
                    self.retry,
                ))
            })
            .child(super::announcement("retained-announcement", said))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retained_read_announces_a_failure_once_across_retries() {
        let mut announcement = RetainedAnnouncement::default();
        let error = errors::NOT_LOADED;
        let at = UNIX_EPOCH;
        announcement.update(at, "Last read earlier.", Some(&error));
        let first = announcement.words.clone();
        assert!(first.contains(error.what.as_ref()));
        announcement.update(at, "Last read earlier.", None);
        assert_eq!(announcement.words, first);
        announcement.update(at, "Last read earlier.", Some(&error));
        assert_eq!(announcement.words, first);
        announcement.update(
            at + std::time::Duration::from_secs(60),
            "Last read later.",
            None,
        );
        assert_eq!(announcement.words.as_ref(), "Last read later.");
    }
}
