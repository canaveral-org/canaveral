//! The sample and choice tile for a Console theme.

use gpui_kit::{
    div, App, ClickEvent, Div, ElementId, FontWeight, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};

use super::{look::hsla, measure, Gap};
use crate::model::{look::Tone, palette::Palette, text::appearance as words, themes::Theme};

pub(crate) fn tile(
    id: ElementId,
    name: String,
    sample: &Palette,
    chosen: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let palette = super::palette(cx);
    let edge = if chosen {
        palette.focus
    } else {
        palette.control_edge
    };
    let surface = if chosen {
        palette.selected
    } else {
        palette.raised
    };
    let card = div()
        .flex()
        .flex_col()
        .gap(measure::SM)
        .w(measure::THEME_TILE_WIDTH)
        .max_w_full()
        .p(measure::SM)
        .rounded(measure::CARD_CORNER)
        .border_1()
        .border_color(hsla(edge))
        .bg(hsla(surface))
        .child(swatch(sample))
        .child(div().child(name.clone()));
    super::pressable(id, name, card, on_click).chosen(chosen)
}

fn swatch(palette: &Palette) -> Div {
    div()
        .flex()
        .items_end()
        .gap(measure::SM)
        .h(measure::BAR)
        .p(measure::SM)
        .rounded(measure::CONTROL_CORNER)
        .bg(hsla(palette.canvas))
        .border_1()
        .border_color(hsla(palette.edge))
        .child(
            div()
                .flex_1()
                .h_full()
                .rounded(measure::MARK_CORNER)
                .bg(hsla(palette.raised))
                .border_1()
                .border_color(hsla(palette.edge))
                .child(
                    div()
                        .m(measure::SM)
                        .w(measure::ICON_LARGE)
                        .h(measure::DOUBLE_EDGE)
                        .rounded(measure::ROUND)
                        .bg(hsla(palette.ink)),
                ),
        )
        .child(
            div()
                .w(measure::ICON_LARGE)
                .h(measure::ICON_SMALL)
                .rounded(measure::MARK_CORNER)
                .bg(hsla(palette.action)),
        )
}

fn block((name, state): (&'static str, &'static str), tone: Option<Tone>, p: &Palette) -> Div {
    let ink = match tone {
        Some(Tone::Danger) => p.danger,
        _ => p.quiet,
    };
    let mark = tone.map_or(p.change, |tone| tone.mark(p));
    let block = div()
        .flex()
        .flex_col()
        .gap(measure::XS)
        .p(measure::MD)
        .rounded(measure::BLOCK_CORNER)
        .bg(hsla(p.raised))
        .border_1()
        .border_color(hsla(tone.map_or(p.change, |_| p.edge)))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
        .child(
            super::line("theme-sample-state", Gap::Small)
                .text_size(measure::DETAIL)
                .text_color(hsla(ink))
                .child(super::mark::mark_in(
                    tone.unwrap_or(Tone::Active),
                    measure::STATUS_MARK,
                    hsla(mark),
                ))
                .child(state),
        );
    match tone {
        Some(_) => block,
        None => block.border_dashed(),
    }
}

/// Healthy, troubled and waiting blocks in the colours of the theme being edited.
pub(crate) fn preview(item: &Theme, cx: &App) -> impl IntoElement {
    let derived = super::theme::derive(item, super::system::contrast(cx));
    let p = derived.palette;
    let sample = super::line("theme-sample", Gap::Related)
        .test_support()
        .role(Role::Image)
        .aria_label(words::SAMPLE)
        .p(measure::MD)
        .rounded(measure::CONTROL_CORNER)
        .bg(hsla(p.canvas))
        .text_color(hsla(p.ink))
        .child(block(words::SAMPLE_WELL, Some(Tone::Active), &p))
        .child(block(words::SAMPLE_TROUBLE, Some(Tone::Danger), &p))
        .child(block(words::SAMPLE_WAITING, None, &p))
        .child(
            div()
                .px(measure::MD)
                .py(measure::SM)
                .rounded(measure::CONTROL_CORNER)
                .bg(hsla(p.action))
                .text_color(hsla(p.action_ink))
                .child(words::SAMPLE_ACTION),
        );
    super::wide_section(
        "theme-preview",
        words::PREVIEW,
        super::column("theme-sample-content", Gap::Small)
            .child(sample)
            .children(derived.adjusted.then(|| {
                div()
                    .child(super::quiet(words::MOVED, cx))
                    .child(super::announcement("colours-adjusted", words::MOVED))
            })),
        cx,
    )
}
