//! Spaces for content. Callers give them children in reading order.

use gpui_kit::{
    AnyElement, App, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Rems, Stateful, Styled as _, Window, div, prelude::FluentBuilder as _,
};

use super::measure;

#[derive(Clone, Copy)]
pub enum Gap {
    None,
    Small,
    Group,
    Sections,
    Related,
}

impl Gap {
    pub(super) fn size(self) -> Rems {
        match self {
            Self::None => measure::NONE,
            Self::Small => measure::SM,
            Self::Group => measure::LG,
            Self::Sections => measure::XL,
            Self::Related => measure::MD,
        }
    }
}

/// A column with a named distance between its children.
pub fn column(id: impl Into<ElementId>, gap: Gap) -> Stateful<Div> {
    column_body(gap).id(id)
}

/// A column whose children are measured together with its caller.
pub(crate) fn column_body(gap: Gap) -> Div {
    div().flex().flex_col().min_w_0().gap(gap.size())
}

/// A line that wraps without cutting off its controls.
pub fn line(id: impl Into<ElementId>, gap: Gap) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_wrap()
        .min_w_0()
        .items_center()
        .gap(gap.size())
}

/// Content of a page under the heading and actions supplied by the frame.
pub fn page(id: impl Into<ElementId>) -> Stateful<Div> {
    column(id, Gap::Sections)
}

/// Keeps a single form or set of instructions easy to read on a wide page.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn form_width(content: impl IntoElement) -> Div {
    div().w_full().max_w(measure::PARAGRAPH).child(content)
}

/// Insets independently scrolling page content by the usual screen margin.
pub(crate) fn inset(content: impl IntoElement) -> Div {
    div().p(measure::XL).child(content)
}

/// Controls and their labels in one bar.
pub fn bar(id: impl Into<ElementId>) -> Stateful<Div> {
    line(id, Gap::Small).min_h(measure::BAR)
}

/// The work and a separate surface that can fill its place when narrow.
pub fn split(work: impl IntoElement, details: Option<AnyElement>) -> impl IntoElement {
    div()
        // A short window gives a page its height without being a flex box.
        .size_full()
        .flex_1()
        .min_h_0()
        .flex()
        .child(div().flex_1().min_w_0().h_full().child(work))
        .children(details)
}

/// A details surface beside a page or across all of it in a narrow window.
pub(crate) fn panel_slot(id: &'static str, narrow: bool) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .h_full()
        .when(narrow, |panel| panel.w_full())
        .when(!narrow, |panel| panel.max_w(super::most_beside()))
}

/// Keeps related input fields on shared columns and aligns their controls.
pub(crate) fn field_columns(fields: impl IntoIterator<Item = AnyElement>) -> Div {
    div()
        .grid()
        .grid_cols(measure::FORM_COLUMNS)
        .items_end()
        .gap(measure::LG)
        .children(fields)
}

pub fn is_narrow(window: &Window, cx: &App) -> bool {
    super::in_points(window.viewport_size().width, cx) < measure::PANEL_WINDOW
}

pub fn is_low(window: &Window, cx: &App) -> bool {
    super::in_points(height(window, cx), cx) < measure::LOW_WINDOW
}

/// The height below the application menu bar.
pub fn height(window: &Window, cx: &App) -> Pixels {
    window.viewport_size().height - super::app_menu::AppMenus::height(window, cx)
}
