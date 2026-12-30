//! A single line of health, with room kept for a short count on small cards.

use gpui_kit::{
    canvas, div, point, App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, TextAlign,
};

use super::{colors, mark, measure};
use crate::model::look::Tone;

pub fn caption(
    id: impl Into<ElementId>,
    tone: Tone,
    text: String,
    short: Option<String>,
    cx: &App,
) -> impl IntoElement {
    let spoken = text.clone();
    let full = gpui_kit::SharedString::from(text);
    let short = short.map(gpui_kit::SharedString::from);
    let ink = colors(cx).quiet;
    let line = canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let font = measure::DETAIL.to_pixels(window.rem_size());
            let mut style = window.text_style();
            style.color = ink;
            let shape = |text: gpui_kit::SharedString| {
                let run = style.to_run(text.len());
                window.text_system().shape_line(text, font, &[run], None)
            };
            let line = shape(full.clone());
            let line = if line.width <= bounds.size.width {
                line
            } else if let Some(short) = &short {
                shape(short.clone())
            } else {
                let ellipsis = shape("…".into()).width;
                let end = line
                    .index_for_x(bounds.size.width - ellipsis)
                    .unwrap_or_default();
                let head = full.get(..end).unwrap_or_default().trim_end();
                shape(format!("{head}…").into())
            };
            let _ = line.paint(
                point(bounds.left(), bounds.top()),
                bounds.size.height,
                TextAlign::Left,
                Some(bounds.size.width),
                window,
                cx,
            );
        },
    );
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(spoken)
        .flex()
        .items_center()
        .gap(measure::SM)
        .min_w_0()
        .h(measure::ICON_LARGE)
        .overflow_hidden()
        .child(
            div()
                .flex_none()
                .child(mark::mark(tone, measure::STATUS_MARK)),
        )
        .child(div().flex_1().min_w_0().h_full().child(line.size_full()))
}
