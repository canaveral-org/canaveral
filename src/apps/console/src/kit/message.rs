//! Text and the live states of content.

use super::{button, measure, problem};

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
use crate::model::{errors, live::LiveState, text::TRY_AGAIN};
use gpui_kit::{
    component::{label::Label, ActiveTheme as _},
    div,
    prelude::FluentBuilder as _,
    App, ClickEvent, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    TestSupportExt as _, Window,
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

/// Paragraphs of text set apart, such as a warning in a dialog.
pub fn note(id: &'static str, texts: Vec<String>, cx: &App) -> impl IntoElement {
    div()
        .id(id)
        .p(measure::MD)
        .rounded(measure::CARD_CORNER)
        .bg(cx.theme().muted)
        .child(paragraphs("text", texts, cx))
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
        [Some(self.name), Some(self.lost), self.kept.map(Into::into)]
            .into_iter()
            .flatten()
            .collect()
    }
}
